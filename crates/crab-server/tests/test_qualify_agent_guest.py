"""Exercise the guest build command with fixed local tool doubles."""
import hashlib
import io
import os
from pathlib import Path
import shlex
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from contextlib import chdir

from prepare_agent_build import manifests, verify
from qualify_agent_guest import build_command, build_report


class BuildTrial(unittest.TestCase):
    def trial(self, target, corrupt=False, stale=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "packages/ui").mkdir(parents=True)
            fixture = b'{"schema":1,"assets":{"index.html":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}}'
            (root / "packages/ui/fixture").write_bytes(fixture)
            digest = hashlib.sha256(fixture).hexdigest()
            npm = root / "npm"
            npm.write_text("""#!/bin/sh
set -eu
test "$npm_config_offline" = true
if test "$1" = ci; then mkdir node_modules; exit; fi
test "$*" = "run build" && test -d node_modules || exit 1
mkdir -p dist
printf x >dist/index.html
cp fixture dist/.crab-ui-build.json
if test "$CORRUPT" = yes; then printf y >dist/index.html; fi
""")
            cargo = root / "cargo"
            cargo.write_text("""#!/bin/sh
set -eu
test -f packages/ui/dist/.crab-ui-build.json
test "$*" = "check --offline --locked -j1 -p crab-server"
echo checked >>checks
output="$CARGO_TARGET_DIR/debug/build/crab-server-test"
mkdir -p "$output"
echo "cargo:rustc-env=CRAB_UI_MANIFEST_SHA256=$MANIFEST" >"$output/output"
""")
            for tool in (npm, cargo):
                tool.chmod(0o755)
            result = subprocess.run(shlex.split(build_command(target)), cwd=root, timeout=10,
                                    env={"PATH": f"{root}:{os.environ['PATH']}", "HOME": directory,
                                         "MANIFEST": "stale" if stale else digest,
                                         "CORRUPT": "yes" if corrupt else "no"},
                                    text=True, capture_output=True)
            checks = root / "checks"
            count = 1 if stale else 2
            self.assertEqual(checks.read_text().splitlines() if checks.exists() else [],
                             ["checked"] * (count if target == "server" and not corrupt else 0))
            return result.returncode, dict(log=result.stdout, timeout=False, truncated=False)

    def test_each_trial_requires_its_own_complete_sequence(self):
        for target in ("server", "ui"):
            with self.subTest(target=target):
                status, output = self.trial(target)
                self.assertEqual(build_report(target, status, output), output["log"].strip())
                with self.assertRaises(SystemExit):
                    build_report("ui" if target == "server" else "server", status, output)

    def test_changed_asset_blocks_the_server_check(self):
        status, output = self.trial("server", corrupt=True)
        self.assertNotEqual(status, 0)
        with self.assertRaises(SystemExit):
            build_report("server", status, output)

    def test_stale_server_receipt_stops_before_recheck(self):
        status, output = self.trial("server", stale=True)
        self.assertNotEqual(status, 0)
        with self.assertRaises(SystemExit):
            build_report("server", status, output)

    def test_guest_exit_and_receipt_must_both_confirm_success(self):
        _, output = self.trial("ui")
        for status, change in [(124, {}), (0, {"timeout": True}), (0, {"truncated": True}),
                               (0, {"log": output["log"] + "private text"})]:
            with self.subTest(status=status, change=change):
                with self.assertRaises(SystemExit) as error:
                    build_report("ui", status, output | change)
                self.assertNotIn("private text", str(error.exception))

    def test_failed_compiler_exit_survives_redaction(self):
        output = dict(log="install 2.0 0\ncold 1.1 0\nassets 1 1\ncheck 1.2 101\nprivate text",
                      timeout=False, truncated=False)
        with self.assertRaisesRegex(SystemExit, "check 1.2 101") as error:
            build_report("server", 1, output)
        self.assertNotIn("private text", str(error.exception))


class RegistryLayer(unittest.TestCase):
    def test_all_local_packages_are_stubbed_including_the_path_patch(self):
        with chdir(Path(__file__).resolve().parents[3]):
            data, names = manifests()
            packages = tomllib.loads(Path("Cargo.lock").read_text())["package"]
        self.assertCountEqual(names, [p["name"] for p in packages if "source" not in p])
        with tarfile.open(fileobj=io.BytesIO(data)) as bundle:
            self.assertIn("crates/crab-server/build.rs", bundle.getnames())
            for entry in bundle:
                if entry.name.endswith(".rs"):
                    self.assertIn(bundle.extractfile(entry).read(), (b"", b"fn main() {}\n"))
                else:
                    self.assertIn(Path(entry.name).name, ("Cargo.toml", "Cargo.lock", "config.toml", "members"))

    def test_layer_refuses_local_artifacts_links_and_escaping_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / "target.tar"
            for name in ("target/debug/deps/libcrab_server-0123456789abcdef.rmeta",
                         "target/debug/build/crab-server-0123456789abcdef/output",
                         "target/../other", "/other", "target/link"):
                with self.subTest(name=name):
                    with tarfile.open(archive, "w") as bundle:
                        bundle.addfile(tarfile.TarInfo("target/debug/deps/libserde.rmeta"))
                    verify(archive, ["crab-server"])
                    with tarfile.open(archive, "a") as bundle:
                        entry = tarfile.TarInfo(name)
                        if name == "target/link":
                            entry.type = tarfile.SYMTYPE
                            entry.linkname = "/other"
                        bundle.addfile(entry)
                    with self.assertRaises(ValueError):
                        verify(archive, ["crab-server"])


if __name__ == "__main__":
    unittest.main()
