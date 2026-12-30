#!/usr/bin/env python3
"""Run the child tests of Cellar's adapter at the revision that the server pins."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib


def pinned_revision(lock):
    packages = tomllib.loads(lock.read_text())["package"]
    sources = {p["source"] for p in packages if p["name"] in ("cellule", "cellule-container")}
    if len(sources) != 1:
        raise SystemExit("Cellar SDK and adapter must come from the same source")
    kind, _, revision = sources.pop().partition("#")
    if not kind.startswith("git+https://github.com/crabbuild/cellar") or len(revision) != 40:
        raise SystemExit("Cellar must be pinned to a Git revision")
    return revision


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cellar", type=Path, help="read-only Cellar checkout containing the pinned commit")
    parser.add_argument("scratch", type=Path, help="short writable path for the Engine socket and sources")
    parser.add_argument("--linux-target", help="build the live test for this Linux Rust target instead of running the protocol tests")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[4]
    revision = pinned_revision(root / "Cargo.lock")
    print(f"Cellar at {revision}", flush=True)
    scratch = args.scratch.resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=scratch) as temporary:
        # The adapter takes its dependencies, lock and fixtures from Cellar's
        # workspace. A shared clone has them all and leaves the checkout alone.
        subprocess.run(["git", "clone", "--quiet", "--shared", "--no-checkout",
                        args.cellar.resolve(strict=True), temporary], check=True)
        subprocess.run(["git", "-C", temporary, "checkout", "--quiet", "--detach", revision], check=True)
        source = Path(temporary) / "crates/cellule-container"
        if args.linux_target:
            # Register one additional integration test in the temporary test
            # harness. Keep the adapter sources, dependencies and lock unchanged.
            shutil.copytree(Path(__file__).with_name("runsc"), source / "tests/runsc")
            # Compile the server's real managed execution and observation code.
            limits = source / "tests/runsc/actions"
            limits.mkdir()
            shutil.copyfile(root / "crates/crab-server/src/actions/plan/limits.rs", limits / "plan.rs")
            for name in ("executor.rs", "sandbox.rs", "shell.cjs"):
                shutil.copyfile(root / "crates/crab-server/src/cells" / name,
                                source / "tests/runsc" / name)
            with (source / "Cargo.toml").open("a") as manifest:
                manifest.write('\n[[test]]\nname = "runsc"\npath = "tests/runsc/main.rs"\n')
            output = subprocess.check_output([
                "cargo", "test", "--locked", "--no-run", "--target", args.linux_target,
                "--test", "runsc", "--message-format=json-render-diagnostics",
            ], cwd=source, text=True)
            binary, = (item["executable"] for item in map(json.loads, output.splitlines())
                       if item.get("executable") and item["target"]["name"] == "runsc")
            shutil.copy2(binary, scratch / "cellar-runsc")
            return
        subprocess.run([
            "cargo", "test", "--locked", "--no-fail-fast", "--test", "child_execution",
            "--test", "named_allocations", "--", "--test-threads=1",
        ], cwd=source, env={**os.environ, "TMPDIR": str(scratch)}, check=True)


if __name__ == "__main__":
    main()
