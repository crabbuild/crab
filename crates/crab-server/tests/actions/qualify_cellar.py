#!/usr/bin/env python3
"""Run the published Cellar adapter's child tests with its exact upstream fixtures."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib


def sdk(lock):
    packages = tomllib.loads(lock.read_text())["package"]
    entry, = (p for p in packages if p["name"] == "cellar-main")
    return entry["version"], entry["checksum"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cellar", type=Path, help="read-only Cellar checkout containing the release commit")
    parser.add_argument("scratch", type=Path, help="short writable path for the Engine socket and sources")
    parser.add_argument("--linux-target", help="build the live test for this Linux Rust target instead of running the protocol tests")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[4]
    compiler = subprocess.check_output(["rustc", "-vV"], text=True)
    host = next(line.removeprefix("host: ") for line in compiler.splitlines() if line.startswith("host: "))
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", host,
    ], cwd=root))
    packages = {}
    for name in ("cellar-main", "cellar-container"):
        package, = (p for p in metadata["packages"] if p["name"] == name)
        if package["source"] != "registry+https://github.com/rust-lang/crates.io-index":
            raise SystemExit(f"{name} must come from crates.io")
        packages[name] = Path(package["manifest_path"]).parent
    revisions = {
        json.loads((path / ".cargo_vcs_info.json").read_bytes())["git"]["sha1"]
        for path in packages.values()
    }
    if len(revisions) != 1:
        raise SystemExit("Cellar SDK and adapter were built from different commits")
    revision = revisions.pop()
    adapter = packages["cellar-container"]
    # The published adapter has its own test lock. Check that it exercises
    # the exact same SDK artifact as the server before running any test.
    version, checksum = sdk(root / "Cargo.lock")
    if sdk(adapter / "Cargo.lock") != (version, checksum):
        raise SystemExit("adapter test lock does not match Crab's Cellar SDK")
    print(f"Cellar {version} at {revision}, SDK sha256 {checksum}", flush=True)
    scratch = args.scratch.resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=scratch) as temporary:
        # These test helpers live outside both published packages.
        # Read committed bytes without checking out or rebuilding upstream.
        for path in (
            "crates/cellar-javascript/tests/support/native.rs",
            "crates/cellar/tests/support/html.rs",
            "crates/cellar/tests/support/container_engine.rs",
            "crates/cellar/tests/support/container_files.rs",
            "crates/cellar/tests/support/store_outage.rs",
            "tools/qualification/provider_contract.rs",
        ):
            target = Path(temporary) / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(subprocess.check_output([
                "git", "-C", args.cellar, "show", f"{revision}:{path}",
            ]))
        source = shutil.copytree(adapter, Path(temporary) / "crates/cellar-container")
        if args.linux_target:
            # Register one additional integration test in the temporary test
            # harness. Keep the adapter sources, dependencies and lock unchanged.
            shutil.copytree(Path(__file__).with_name("runsc"), source / "tests/runsc")
            # Compile the server's real managed execution and observation code.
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
