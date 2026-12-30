"""Exercise the guest build command with fixed local tool doubles."""
import hashlib
import io
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from contextlib import chdir

from prepare_agent_build import manifests, verify
from qualify_agent_guest import build_command, build_report, checkout_command


def commit_fixture():
    subprocess.run(["git", "add", "-f", "."], check=True)
    subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                    "commit", "-qm", "fixture"], check=True)


class BuildTrial(unittest.TestCase):
    def test_checkout_verifier_fits_and_checks_the_exported_revision(self):
        with tempfile.TemporaryDirectory() as directory, chdir(directory):
            subprocess.run(["git", "init", "-q", "--template=", "--object-format=sha1"], check=True)
            suite = Path("crates/crab-server/tests/test_qualify_agent_session.py")
            suite.parent.mkdir(parents=True)
            suite.write_text('print("checked")\n')
            commit_fixture()
            tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True).strip()
            for pin, status in ((tree, 0), ("0" * 40, 1)):
                result = subprocess.run(["/bin/sh", "-ec", checkout_command(pin)], text=True, capture_output=True)
                self.assertEqual(result.returncode, status)
                self.assertEqual(result.stdout, "verified 1 files and 0 links\nchecked\n" if not status else "")

    def issue_inputs(self, root):
        driver = Path(__file__).resolve().with_name("agent_build.py")
        with chdir(root):
            def git(*args):
                return subprocess.check_output(["git", *args], text=True).strip()

            def probe(*args):
                trial = subprocess.run([sys.executable, "-I", "-S", driver, *args],
                                       text=True, capture_output=True, timeout=30,
                                       env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}"})
                self.assertEqual(trial.stderr, "")
                return trial.returncode, trial.stdout

            rust = Path("crates/crab-server/src/api/agents/excerpt.rs")
            ui = Path("packages/ui/src/features/agents/issue.tsx")
            for path in (rust, ui):
                path.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(driver.parents[3] / path, path)
            other = Path("other.rs")
            other.write_bytes(b"// original\r\n")
            link = Path("source")
            link.symlink_to(other)
            git("add", "-f", ".")
            tree = git("write-tree")
            fixed = rust.read_text()
            rust.write_text(fixed.split("#[cfg(test)]")[0].replace(
                "if take < line.len()", "if take < line.len() || out.len() == LIMIT"))
            ui.write_text("broken")
            commit_fixture()
            self.assertEqual(probe("regression"), (7, "excerpt clipped\n"))
            rust.write_text("broken")
            self.assertEqual(probe("regression"), (1, ""))
            rust.write_text(fixed)
            self.assertEqual(probe("regression"), (1, ""))
            self.assertEqual(probe("repair", tree, "a" * 40), (1, ""))
            shutil.copyfile(driver.parents[3] / ui, ui)
            # Each failure leaves the same reviewed index. No build program
            # should start or log private bytes from a different checkout.
            def refused():
                self.assertEqual(probe("repair", tree, "a" * 40), (1, ""))
                self.assertEqual(git("write-tree"), tree)

            other.write_bytes(b"// original\n")
            refused()
            other.write_bytes(b"// original\r\n")
            other.chmod(0o755)
            refused()
            other.chmod(0o644)
            link.unlink()
            link.symlink_to(ui)
            refused()
            link.unlink()
            link.symlink_to(other)
            extra = Path("extra.rs")
            extra.touch()
            refused()
            extra.unlink()
            return [tree, "a" * 40]

    def test_repair_requires_the_original_failure_and_both_restored_files(self):
        status, output = self.trial("repair")
        self.assertEqual(status, 0)
        self.assertEqual([line.split()[0] for line in output["log"].splitlines()],
                         ["excerpt", "install", "tests", "cold", "assets", "build", "runtime"])

    def trial(self, target, corrupt=False, stale=False, runtime='valid'):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "packages/ui").mkdir(parents=True)
            guest = root / "crates/crab-server/tests/agent_build.py"
            guest.parent.mkdir(parents=True)
            for name in ("agent_build.py", "verify_agent_tree.py"):
                shutil.copyfile(Path(__file__).with_name(name), guest.with_name(name))
            if runtime == "cached":
                cached = root / "target/debug/crab-server"
                cached.parent.mkdir(parents=True)
                cached.touch()
            fixture = b'{"schema":1,"assets":{"index.html":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}}'
            (root / "packages/ui/fixture").write_bytes(fixture)
            digest = hashlib.sha256(fixture).hexdigest()
            npm = root / "npm"
            npm.write_text("""#!/bin/sh
set -eu
test "$npm_config_offline" = true
if test "$1" = ci; then mkdir node_modules; exit; fi
if test "$*" = "test -- --maxWorkers=1"; then test -d node_modules; exit; fi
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
test "$*" = "$CARGO_ACTION --offline --locked -j1 -p crab-server"
echo checked >>checks
output="$CARGO_TARGET_DIR/debug/build/crab-server-test"
mkdir -p "$output"
echo "cargo:rustc-env=CRAB_UI_MANIFEST_SHA256=$MANIFEST" >"$output/output"
if test "$1" = build; then
    exe="$CARGO_TARGET_DIR/debug/crab-server"
    cat >"$exe" <<'SH'
#!/bin/sh
set -eu
test "$*" = "--config crates/crab-server/deploy/server.example.toml cells runtime"
if test "$RUNTIME" = source; then GIT_SHA=wrong; fi
if test "$RUNTIME" = digest; then MANIFEST=wrong; fi
printf '{"runtime":"cellar","build":{"source_revision":"%s","ui_manifest_sha256":"%s"}}' "$GIT_SHA" "$MANIFEST"
SH
    chmod +x "$exe"
fi
""")
            for tool in (npm, cargo):
                tool.chmod(0o755)
            with chdir(root):
                subprocess.run(["git", "init", "-q", "--template=", "--object-format=sha1"], check=True)
                if target == "repair":
                    extra = self.issue_inputs(root)
                else:
                    extra = []
                    commit_fixture()
            binary = target in ("binary", "repair")
            result = subprocess.run([*shlex.split(build_command(target)), *extra], cwd=root, timeout=30,
                                    env={"PATH": f"{root}:{os.environ['PATH']}", "HOME": directory,
                                         "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", Path.home() / ".rustup"),
                                         "CARGO_ACTION": "build" if binary else "check",
                                         "RUNTIME": runtime,
                                         "MANIFEST": "stale" if stale else digest,
                                         "CORRUPT": "yes" if corrupt else "no"},
                                    text=True, capture_output=True)
            checks = root / "checks"
            count = 1 if stale or binary else 2
            self.assertEqual(checks.read_text().splitlines() if checks.exists() else [],
                             ["checked"] * (count if target != "ui" and not corrupt and runtime != "cached" else 0))
            return result.returncode, dict(log=result.stdout, timeout=False, truncated=False)

    def test_build_guest_checks_actual_sources_before_install(self):
        driver = Path(__file__).resolve().with_name("agent_build.py")
        with tempfile.TemporaryDirectory() as directory, chdir(directory):
            subprocess.run(["git", "init", "-q", "--template=", "--object-format=sha1"], check=True)
            source = Path("packages/ui/input")
            source.parent.mkdir(parents=True)
            source.write_text("reviewed")
            npm = Path("npm")
            npm.write_text("#!/bin/sh\ntouch started\nexit 1\n")
            npm.chmod(0o755)
            commit_fixture()
            source.write_text("changed")
            for staged in (False, True):
                if staged:
                    subprocess.run(["git", "add", "--", source], check=True)
                for target in ("ui", "server", "binary"):
                    with self.subTest(target=target, staged=staged):
                        marker = source.parent / "started"
                        marker.unlink(missing_ok=True)
                        result = subprocess.run([sys.executable, "-I", "-S", driver, target],
                                                env={"PATH": f"{directory}:{os.environ['PATH']}"},
                                                text=True, capture_output=True, timeout=15)
                        self.assertFalse(marker.exists())
                        self.assertEqual((result.returncode, result.stdout, result.stderr), (1, "", ""))

    def test_each_trial_requires_its_own_complete_sequence(self):
        for target in ("server", "ui", "binary"):
            with self.subTest(target=target):
                status, output = self.trial(target)
                self.assertEqual(build_report(target, status, output), output["log"].strip())
                with self.assertRaises(SystemExit):
                    build_report("ui" if target == "server" else "server", status, output)

    def test_binary_must_be_fresh_and_match_both_checkout_and_ui(self):
        for runtime in ("cached", "digest", "source"):
            with self.subTest(runtime=runtime):
                status, output = self.trial("binary", runtime=runtime)
                self.assertNotEqual(status, 0)
                self.assertNotIn("runtime", output["log"])
                with self.assertRaises(SystemExit):
                    build_report("binary", status, output)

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
                         "target/debug/crab-server", "target/debug/crab-server.d",
                         "target/debug/libcrab_server.rlib",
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
