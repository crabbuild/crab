"""Verify product module trees and embedded files without compiling either product."""

import argparse
import json
from pathlib import Path
import subprocess

from check_affected import LANCE, LANCE_SOURCES, ROOT


def targets(cargo, manifest):
    metadata = json.loads(subprocess.check_output([
        cargo, "metadata", "--locked", "--no-deps", "--format-version", "1",
        "--manifest-path", manifest,
    ], cwd=ROOT))
    return {
        Path(package["manifest_path"]).relative_to(ROOT): [
            Path(target["src_path"]).relative_to(ROOT) for target in package["targets"]
        ]
        for package in metadata["packages"]
        if package["name"].startswith(("crab-server", "crab-cli", "crab-lance-reader"))
    }


def trace(cargo, packages):
    roots = [target for group in packages.values() for target in group]
    output = subprocess.check_output([cargo, "xtask", "source-inputs", *roots], cwd=ROOT, text=True)
    modules, embeds = set(), set()
    for line in output.splitlines():
        kind, path = line.split("\t", 1)
        (modules if kind == "module" else embeds).add(Path(path))
    return modules, embeds


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cargo", default="cargo")
    cargo = parser.parse_args().cargo
    products = targets(cargo, "Cargo.toml")
    reader = targets(cargo, LANCE / "Cargo.toml")
    modules, embeds = trace(cargo, products)
    decoder, assets = trace(cargo, reader)
    external = {path for path in decoder | assets if not path.is_relative_to(LANCE)}
    errors = []
    for path in sorted(external ^ LANCE_SOURCES):
        errors.append(f"{path}: Lance source imports and check_affected.LANCE_SOURCES disagree")

    files = subprocess.check_output([
        "git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "cli", "server",
    ], cwd=ROOT, text=True)
    for path in sorted(set(map(Path, files.rstrip("\0").split("\0")))):
        if not (ROOT / path).is_file():
            continue
        if path.name == "Cargo.toml" and path not in products and path not in reader:
            errors.append(f"{path}: unregistered product manifest")
        if path.suffix != ".rs":
            continue
        # The Cellar qualification driver stages this adapter in Cellar's own test harness.
        if path.parent == Path("server/tests/actions/runsc") and path.name in {"host.rs", "main.rs"}:
            continue
        owner = decoder if path.is_relative_to(LANCE) else modules
        if path not in owner:
            errors.append(f"{path}: unreachable from Cargo targets")
    if errors:
        raise SystemExit("\n".join(errors))
    count = len(modules | embeds | decoder | assets)
    print(f"ok: traced {count} inputs across {len(products) + len(reader)} product packages")


if __name__ == "__main__":
    main()
