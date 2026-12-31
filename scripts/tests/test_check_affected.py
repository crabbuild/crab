from contextlib import redirect_stdout
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from scripts.check_affected import ROOT, affected, changed_paths, run_targets


def package(directory, name, *dependencies):
    return {
        "manifest_path": f"/repo/{directory}/Cargo.toml",
        "name": name,
        "dependencies": [{"name": dep} for dep in dependencies],
    }


class AffectedPackages(unittest.TestCase):
    def test_changed_paths_reach_transitive_consumers(self):
        packages = [
            package("cli", "crab-cli", "crab-types"),
            package("crates/crab-types", "crab-types"),
            package("server", "crab-server", "crab-server-a", "crab-server-b"),
            package("server/crates/a", "crab-server-a", "crab-types", "crab-server-c"),
            package("server/crates/b", "crab-server-b"),
            package("server/crates/c", "crab-server-c", "crab-server-a"),
        ]
        metadata = {"workspace_root": "/repo", "packages": packages}
        all_names = {p["name"] for p in packages}
        for changes, expected in [
            ([], set()),
            (["server/crates/c/query.sql"], {"crab-server-c", "crab-server-a", "crab-server"}),
            (["cli/schemas/x.json", "server/schema.graphql"], {"crab-cli", "crab-server"}),
            (["packages/web/crab.optimized.svg"], {"crab-server"}),
            (["packages/ui/src/app.tsx"], {"crab-server"}),
            (["crates/crab-types/src/lib.rs"], all_names - {"crab-server-b"}),
            (["crates/removed/Cargo.toml"], all_names),
            (["Cargo.lock"], all_names),
        ]:
            with self.subTest(paths=changes):
                self.assertEqual(affected(metadata, map(Path, changes)), expected)

    def test_local_edits_include_new_files_but_ci_only_compares_commits(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def git(*args):
                subprocess.run(["git", *args], check=True, cwd=root)

            git("init", "--quiet")
            (root / "file.rs").write_text("before")
            (root / ".gitignore").write_text("ignored/\n")
            git("add", ".")
            git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "-qm", "initial")
            (root / "file.rs").write_text("after")
            (root / "new file.rs").touch()
            (root / "staged.rs").touch()
            git("add", "staged.rs")
            (root / "ignored").mkdir()
            (root / "ignored/file").touch()
            self.assertCountEqual(changed_paths(None, root), [
                Path("new file.rs"), Path("file.rs"), Path("staged.rs"),
            ])
            self.assertEqual(changed_paths("HEAD", root), [])
            self.assertEqual(changed_paths("0" * 40, root), [Path("Cargo.toml")])

    def test_application_only_edit_reports_skipped_tests_and_next_command(self):
        output = io.StringIO()
        with patch.dict(os.environ, GITHUB_STEP_SUMMARY=""), redirect_stdout(output), \
                patch("subprocess.call") as cargo:
            self.assertEqual(run_targets("test", {"crab-server"}), 0)
        cargo.assert_not_called()
        self.assertIn("Skipped. No private library tests selected.", output.getvalue())
        self.assertIn("cargo check --locked -p crab-server", output.getvalue())

    def test_ci_summary_records_duration_and_propagates_cargo_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            summary = Path(directory) / "summary"
            names = {"crab-server", "crab-server-graphql"}
            with patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(summary)), \
                    patch("subprocess.call", side_effect=[101, 0]) as cargo, \
                    patch("time.monotonic", side_effect=[1, 3.5, 5, 9]), \
                    redirect_stdout(io.StringIO()):
                self.assertEqual(run_targets("test", names), 101)
                cargo.assert_called_with(
                    ["cargo", "test", "--locked", "-p", "crab-server-graphql"], cwd=ROOT)
                self.assertEqual(run_targets("check", names), 0)
                cargo.assert_called_with(
                    ["cargo", "check", "--locked", "-p", "crab-server"], cwd=ROOT)
            report = summary.read_text()
            self.assertIn("Failed in 2.50 s for crab-server-graphql", report)
            self.assertIn("Passed in 4.00 s for crab-server.", report)
