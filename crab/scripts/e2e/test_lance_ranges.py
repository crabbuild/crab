"""Protocol checks for the parent side of the Lance qualification worker."""

import base64
import io
import json
import random
import shutil
import struct
import tempfile
import unittest
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from lance_ranges import pinned_reader, sandbox, scan, serve

DATA = "table/data/part.lance"


def messages(*commands):
    output = b"".join(json.dumps(c).encode() + b"\n" for c in commands)
    return SimpleNamespace(stdin=io.BytesIO(), stdout=io.BytesIO(output))


class ReaderProtocol(unittest.TestCase):
    def test_unknown_platform_has_no_unconfined_launcher(self):
        with (
            patch("lance_ranges.sys.platform", "unknown"),
            self.assertRaisesRegex(RuntimeError, "No Lance sandbox"),
        ):
            sandbox(Path("reader"), Path("scratch"))

    def test_incompatible_reader_cannot_request_private_input(self):
        fetch = Mock()
        with (
            patch("lance_ranges.shutil.which", return_value="/usr/bin/true"),
            self.assertRaisesRegex(RuntimeError, "Unsupported or unavailable"),
        ):
            scan({DATA: 4}, fetch, 1)
        fetch.assert_not_called()

    def test_missing_reader_names_the_required_binary_before_fetching(self):
        fetch = Mock()
        with (
            patch("lance_ranges.shutil.which", return_value=None),
            self.assertRaisesRegex(FileNotFoundError, "crab-lance-reader"),
        ):
            scan({}, fetch, 1)
        fetch.assert_not_called()

    def test_rejects_unverified_http_bytes_before_replying_to_reader(self):
        for status, header, body in [
            (200, None, b"data"),
            (206, "bytes 0-3/5", b"data"),
            (206, "bytes 0-3/4", b"bad!"),
            (206, "bytes 0-3/4", b"dat"),
            (206, "bytes 0-3/4", b"data!"),
        ]:
            with self.subTest(status=status, header=header, body=body):
                session = Mock()
                response = Mock(
                    status_code=status,
                    headers={"Content-Range": header},
                    raw=io.BytesIO(body),
                )
                session.get.return_value = nullcontext(response)
                child = messages(["read", DATA, 0, 4])

                def read(files, fetch, version, page, child=child):
                    return serve(child, files, fetch)

                with (
                    tempfile.TemporaryDirectory() as tmp,
                    patch("lance_ranges.scan", read),
                ):
                    root = Path(tmp)
                    (root / DATA).parent.mkdir(parents=True)
                    (root / DATA).write_bytes(b"data")
                    with self.assertRaises(ValueError):
                        pinned_reader(
                            session, "/api", "a" * 40, root, "table", {DATA: 4}, 1
                        )
                self.assertEqual(child.stdin.getvalue(), b"")

    def test_only_declared_table_entries_can_trigger_io(self):
        for key in (
            "table/../secret",
            "/etc/passwd",
            "s3://bucket/file",
            "file:///table/data/part.lance",
            "table/data/other.lance",
        ):
            with self.subTest(key=key):
                child = messages(["size", key], ["read", key, 0, 1])
                fetch = Mock()
                with self.assertRaisesRegex(ValueError, "Unknown reader request"):
                    serve(child, {DATA: 10}, fetch)
                self.assertEqual(child.stdin.getvalue(), struct.pack("<Q", 0))
                fetch.assert_not_called()

    def test_rejects_bad_offsets_before_fetching(self):
        for start, end in [
            (-1, 1),
            (0, 0),
            (2, 1),
            (0, (4 << 20) + 1),
            (8 << 20, (8 << 20) + 1),
        ]:
            with self.subTest(start=start, end=end):
                child = messages(["read", DATA, start, end])
                fetch = Mock()
                with self.assertRaisesRegex(ValueError, "range"):
                    serve(child, {DATA: 8 << 20}, fetch)
                fetch.assert_not_called()

    def test_total_requested_bytes_are_bounded_even_for_repeated_reads(self):
        child = messages(*([["read", DATA, 0, 4 << 20]] * 5))
        fetch = Mock(return_value=bytes(4 << 20))
        with self.assertRaisesRegex(ValueError, "range"):
            serve(child, {DATA: 8 << 20}, fetch)
        self.assertEqual(fetch.call_count, 4)

    def test_truncated_range_is_never_forwarded(self):
        child = messages(["read", DATA, 0, 4])
        with self.assertRaisesRegex(ValueError, "Truncated"):
            serve(child, {DATA: 10}, Mock(return_value=b"abc"))
        self.assertEqual(child.stdin.getvalue(), b"")

    def test_ipc_frame_must_be_complete_and_bounded(self):
        for size in [0, -1, (1 << 20) + 1]:
            with (
                self.subTest(size=size),
                self.assertRaisesRegex(ValueError, "Arrow frame"),
            ):
                serve(messages(["ipc", size, 1]), {}, Mock())
        with self.assertRaisesRegex(RuntimeError, "Incomplete"):
            serve(messages(["ipc", 8, 1]), {}, Mock())


@unittest.skipUnless(
    shutil.which("crab-lance-reader"), "build the isolated reader first"
)
class SandboxedReader(unittest.TestCase):
    def nearest(self, root, version, vector, review, k=2):
        files = {
            "table/" + str(p.relative_to(root)): p.read_bytes()
            for p in root.rglob("*")
            if p.is_file()
        }
        result, trace = scan(
            {k: len(v) for k, v in files.items()},
            lambda key, start, end: files[key][start:end],
            version,
            nearest={
                "field": "vector",
                "key": "id",
                "vector": vector,
                "k": k,
                "review": review,
            },
        )
        self.assertTrue(any("/_indices/" in key for key, _, _ in trace))
        return result, trace

    def test_native_nearest_exceeds_the_prepared_search_row_limit(self):
        import lancedb
        import numpy as np
        import pyarrow as pa
        from lancedb.index import IvfFlat

        with tempfile.TemporaryDirectory() as tmp:
            vectors = np.random.default_rng(19).random((32768, 128), dtype=np.float32)
            data = pa.table(
                {
                    "id": np.arange(len(vectors)),
                    "vector": pa.FixedSizeListArray.from_arrays(vectors.flatten(), 128),
                }
            )
            table = lancedb.connect(tmp).create_table("test", data=data)
            table.create_index("vector", config=IvfFlat(num_partitions=32))
            result, trace = self.nearest(
                Path(tmp) / "test.lance", table.version, vectors[-1].tolist(), False
            )
            self.assertEqual(
                result["hits"][0], {"key": "32767", "distance": 0, "row_idx": None}
            )
            self.assertLessEqual(len(trace), 64)
            self.assertLess(sum(end - start for _, start, end in trace), 4 << 20)

            # Compare against exact neighbors on the same trained index. Keep
            # the cheap two-result request above under its original budget.
            query = np.random.default_rng(31).random(128, dtype=np.float32)
            exact = set(np.argsort(((vectors - query) ** 2).sum(axis=1))[:10])
            wide, reads = self.nearest(
                Path(tmp) / "test.lance", table.version, query.tolist(), False, k=10
            )
            self.assertGreater(wide["probes"], result["probes"])
            self.assertEqual(wide["partitions"], 32)
            self.assertGreaterEqual(
                len(exact.intersection(int(hit["key"]) for hit in wide["hits"])), 7
            )
            self.assertLessEqual(len(reads), 96)
            self.assertLess(sum(end - start for _, start, end in reads), 16 << 20)

    def test_nearest_reads_index_and_includes_unindexed_live_rows(self):
        import lancedb
        from lancedb.index import IvfFlat

        with tempfile.TemporaryDirectory() as tmp:
            db = lancedb.connect(tmp)
            table = db.create_table(
                "test",
                data=[{"id": i, "vector": [float(i), 1.0]} for i in range(512)],
            )
            table.create_index("vector", config=IvfFlat(num_partitions=2))
            table.delete("id = 0")
            table.add([{"id": 9007199254740993, "vector": [0.0, 1.0]}])
            root = Path(tmp) / "test.lance"
            result, trace = self.nearest(root, table.version, [0, 1], True)
            self.assertEqual(
                [h["key"] for h in result["hits"]], ["9007199254740993", "1"]
            )
            self.assertEqual([h["row_idx"] for h in result["hits"]], [511, 0])
            self.assertEqual(result["indexed_fragments"], 1)
            self.assertEqual(result["fragments"], 2)
            self.assertLessEqual(len(trace), 32)
            self.assertLess(sum(end - start for _, start, end in trace), 256 << 10)

    def test_indexed_edit_validates_large_data_using_bounded_ranges(self):
        import lancedb
        from lancedb.index import BTree

        with tempfile.TemporaryDirectory() as tmp:
            db = lancedb.connect(tmp)
            table = db.create_table(
                "test", data=[{"id": 1, "label": "one"}, {"id": 2, "label": "two"}]
            )
            table.create_index("id", config=BTree())
            version = table.version
            root = Path(tmp) / "test.lance"

            def run(rev, **kwargs):
                files = {
                    "table/" + str(p.relative_to(root)): p
                    for p in root.rglob("*")
                    if p.is_file() and "_indices" not in p.parts
                }

                def fetch(key, start, end):
                    with files[key].open("rb") as source:
                        source.seek(start)
                        return source.read(end - start)

                return scan(
                    {k: p.stat().st_size for k, p in files.items()},
                    fetch,
                    rev,
                    **kwargs,
                )

            self.assertEqual(run(version)[0]["id"].to_pylist(), [1, 2])
            label = base64.b64encode(random.Random(17).randbytes(1 << 20)).decode()
            draft, _ = run(
                version,
                changes=[
                    {"op": "update", "row_idx": 0, "values": '{"id":3}'},
                    {"op": "delete", "row_idx": 1},
                    {"op": "append", "values": json.dumps({"id": 4, "label": label})},
                ],
            )
            additions = draft["files"]
            for path, encoded in additions.items():
                self.assertRegex(
                    path, r"^(data|_versions|_transactions|_deletions)/[\w.-]+$"
                )
                self.assertNotIn("..", path)
                target = root / path
                target.parent.mkdir(exist_ok=True)
                with target.open("xb") as out:
                    out.write(base64.b64decode(encoded))
            self.assertGreater(
                max((root / p).stat().st_size for p in additions), 900 * 1024
            )
            required, trace = run(version + 1, validate=True)
            self.assertEqual(set(required), set(additions))
            self.assertLessEqual(len(trace), 24)
            self.assertLess(sum(end - start for _, start, end in trace), 128 << 10)
            table.checkout_latest()
            self.assertEqual(sorted(table.to_arrow()["id"].to_pylist()), [3, 4])
