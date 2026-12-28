"""Protocol checks for the parent side of the Lance qualification worker."""

import io
import json
import struct
import tempfile
import unittest
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from lance_ranges import pinned_reader, serve

DATA = "table/data/part.lance"


def messages(*commands):
    output = b"".join(json.dumps(c).encode() + b"\n" for c in commands)
    return SimpleNamespace(stdin=io.BytesIO(), stdout=io.BytesIO(output))


class ReaderProtocol(unittest.TestCase):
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
