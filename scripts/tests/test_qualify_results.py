"""Exercise Results source binding and native package selection."""
import hashlib
import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "qualify_results.py"
SPEC = importlib.util.spec_from_file_location("qualify_results", SCRIPT)
qualification = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(qualification)


class SourceBindingTests(unittest.TestCase):
    def test_results_workflow_changes_invalidate_the_source_binding(self):
        target = Path(os.environ["CARGO_TARGET_DIR"])
        target.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=target) as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--initial-branch=main", str(root)],
                           check=True, capture_output=True)
            for name in ["desktop.yml", "workflow-native.yml", "sdk.yml"]:
                with self.subTest(workflow=name):
                    workflow = root / ".github/workflows" / name
                    workflow.parent.mkdir(parents=True, exist_ok=True)
                    workflow.write_text("jobs: {native: {runs-on: windows-2022}}\n")
                    # Match tracked producers without global ignore rules.
                    subprocess.run(["git", "-C", str(root), "add", "--force", str(workflow)],
                                   check=True, capture_output=True)
                    with patch.object(qualification, "ROOT", root):
                        before = qualification.source_tree()
                        workflow.write_text("jobs: {native: {runs-on: macos-15}}\n")
                        self.assertNotEqual(qualification.source_tree(), before)

    def test_complex_example_changes_invalidate_the_source_binding(self):
        with tempfile.TemporaryDirectory(dir=os.environ["CARGO_TARGET_DIR"]) as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--initial-branch=main", str(root)],
                           check=True, capture_output=True)
            template = root / "packages/web/public/examples/ml-results-lab/templates/decision.json"
            template.parent.mkdir(parents=True)
            template.write_text('{"params": []}\n')
            subprocess.run(["git", "-C", str(root), "add", "--force", str(template)],
                           check=True, capture_output=True)
            with patch.object(qualification, "ROOT", root):
                before = qualification.source_tree()
                template.write_text('{"params": [{"name": "threshold"}]}\n')
                self.assertNotEqual(qualification.source_tree(), before)


class PackageBindingTests(unittest.TestCase):
    def test_native_package_binding_uses_the_current_platform_and_architecture(self):
        return_platform = {"Darwin": "darwin", "Linux": "linux", "Windows": "win32"}
        layouts = [
            ("Darwin", "arm64", "mac-arm64/Crab.app/Contents/MacOS/Crab", ""),
            ("Darwin", "x64", "mac-x64/Crab.app/Contents/MacOS/Crab", ""),
            ("Linux", "x64", "linux-x64/Crab", ""),
            ("Windows", "x64", "win-x64/Crab.exe", ".exe"),
        ]
        with tempfile.TemporaryDirectory(dir=os.environ["CARGO_TARGET_DIR"]) as directory:
            root = Path(directory)
            for system, machine, relative, suffix in layouts:
                app = root / "packages/desktop/release/native-shell" / relative
                app.parent.mkdir(parents=True)
                app.write_bytes(f"{machine}-{system}-application".encode())
                resources = app.parent.parent / "Resources" if system == "Darwin" else app.parent / "resources"
                (resources / "agent").mkdir(parents=True)
                for name in ("crab", "crab-desktop-agent"):
                    (resources / "agent" / (name + suffix)).write_bytes(f"{machine}-{system}-{name}".encode())
                for file in ("dist/index.html", "dist-services/main.cjs"):
                    (resources / file).parent.mkdir()
                    (resources / file).write_bytes(file.encode())
            for system, machine, _, _ in layouts:
                with self.subTest(system=system, machine=machine), \
                     patch.object(qualification, "ROOT", root), \
                     patch.object(qualification.platform, "system", return_value=system), \
                     patch.object(qualification.native.sys, "platform", return_platform[system]), \
                     patch.object(qualification.native.subprocess, "check_output", return_value=machine), \
                     patch.dict("os.environ", {"CRAB_PACKAGED_APP": ""}):
                    proof = {"binaries": {}}
                    qualification.desktop_proof(proof)
                    expected = {key: hashlib.sha256(f"{machine}-{system}-{name}".encode()).hexdigest()
                                for key, name in [("packaged_cli", "crab"), ("agent", "crab-desktop-agent")]}
                    shell = hashlib.sha256(f"{machine}-{system}-application".encode())
                    digest = hashlib.sha256(shell.digest())
                    for file in (b"dist/index.html", b"dist-services/main.cjs"):
                        digest.update(file + b"\0" + hashlib.sha256(file).digest())
                    expected["application"] = digest.hexdigest()
                    self.assertEqual(proof["binaries"], expected)

    def test_a_foreign_package_cannot_replace_a_missing_native_package(self):
        with tempfile.TemporaryDirectory(dir=os.environ["CARGO_TARGET_DIR"]) as directory:
            root = Path(directory)
            app = root / "packages/desktop/release/native-shell/mac-arm64/Crab.app/Contents/MacOS/Crab"
            app.parent.mkdir(parents=True)
            app.touch()
            with patch.object(qualification, "ROOT", root), \
                 patch.object(qualification.platform, "system", return_value="Windows"), \
                 patch.object(qualification.native.sys, "platform", "win32"), \
                 patch.object(qualification.native.subprocess, "check_output", return_value="x64"), \
                 patch.dict("os.environ", {"CRAB_PACKAGED_APP": ""}):
                with self.assertRaisesRegex(RuntimeError, "Build the unpacked desktop"):
                    qualification.desktop_proof({"binaries": {}})


if __name__ == "__main__":
    unittest.main()
