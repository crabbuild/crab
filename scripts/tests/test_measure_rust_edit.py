from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from scripts.measure_rust_edit import benchmark, measure


class RustEditBenchmark(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "lib.rs"
        self.path.write_bytes(b"const ROWS: usize = 42;\r\n")
        self.edit = (self.path, "42", "42_usize")
        self.output = io.StringIO()

    def test_median_excludes_warmup_and_alternates_exact_bytes(self):
        seen = []
        times = iter([100, 4, 2, 3])

        def run(command):
            seen.append(self.path.read_bytes())
            return {"seconds": next(times)}

        with patch("scripts.measure_rust_edit.measure", run), redirect_stdout(self.output):
            benchmark([], 3, self.edit)
        original = self.path.read_bytes()
        alternate = original.replace(b"42", b"42_usize")
        self.assertEqual(seen, [original, alternate, original, alternate])
        self.assertEqual(json.loads(self.output.getvalue().splitlines()[-1]),
                         {"median_s": 3, "range_s": [2, 4]})

    def test_failed_cargo_restores_original(self):
        original = self.path.read_bytes()
        with patch("scripts.measure_rust_edit.measure", side_effect=[{}, KeyboardInterrupt]), \
                redirect_stdout(self.output), self.assertRaises(KeyboardInterrupt):
            benchmark([], 1, self.edit)
        self.assertEqual(self.path.read_bytes(), original)

    def test_concurrent_edit_survives(self):
        def run(command):
            self.path.write_bytes(b"new work")
            return {}

        with patch("scripts.measure_rust_edit.measure", run), \
                redirect_stdout(self.output), self.assertRaises(RuntimeError):
            benchmark([], 1, self.edit)
        self.assertEqual(self.path.read_bytes(), b"new work")

    def test_ambiguous_edit_is_rejected_before_warmup(self):
        self.path.write_text("42 + 42")
        with self.assertRaises(ValueError):
            benchmark([], 1, self.edit)

    def test_rebuilt_units_distinguish_tests_and_ignore_cached_artifacts(self):
        program = """
import json
for fresh, test in [(True, False), (False, True)]:
    print(json.dumps(dict(reason="compiler-artifact", fresh=fresh, profile=dict(test=test),
                          target=dict(name="server", kind=["lib"]))))
"""
        sample = measure([sys.executable, "-c", program])
        self.assertEqual(sample["rebuilt"], [["server", ["lib"], True]])

    def test_nonzero_exit_is_not_a_measurement(self):
        with self.assertRaises(subprocess.CalledProcessError):
            measure([sys.executable, "-c", "raise SystemExit(3)"])
