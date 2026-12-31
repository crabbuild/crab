"""Run private library tests or check the products affected by a Git diff."""

import argparse
import json
import os
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = {"crab-cli", "crab-server"}


def affected(metadata, paths):
    root = Path(metadata["workspace_root"])
    packages = metadata["packages"]
    directories = {
        Path(p["manifest_path"]).parent.relative_to(root): p["name"] for p in packages
    }
    selected = set()
    for path in paths:
        # Start at the deepest manifest so a leaf edit does not select siblings.
        owner = next((directories[d] for d in path.parents if d in directories), None)
        if owner:
            selected.add(owner)
        elif path.is_relative_to("packages/ui") or path == Path("packages/web/crab.optimized.svg"):
            selected.add("crab-server")
        else:
            # Workspace inputs, removed manifests and unowned sources can affect
            # every crate. Never silently drop a deleted or renamed package.
            return set(directories.values())

    # Use declared edges including optional, target-specific, build and dev
    # dependencies. Dev cycles are possible, so visit each package just once.
    consumers = {}
    for package in packages:
        for dependency in package["dependencies"]:
            consumers.setdefault(dependency["name"], set()).add(package["name"])
    pending = list(selected)
    while pending:
        for name in consumers.get(pending.pop(), ()):
            if name not in selected:
                selected.add(name)
                pending.append(name)
    return selected


def changed_paths(base, root=ROOT):
    if base is not None and not base.strip("0"):
        # A workflow without a comparison commit must run every check.
        return [Path("Cargo.toml")]

    revisions = [base, "HEAD"] if base else ["HEAD"]
    diff = subprocess.check_output(
        ["git", "diff", "--no-renames", "--name-only", "-z", *revisions, "--"], cwd=root
    )
    if base is None:
        diff += subprocess.check_output(
            ["git", "ls-files", "--others", "--exclude-standard", "-z"], cwd=root
        )
    return [Path(os.fsdecode(p)) for p in diff.split(b"\0") if p]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["test", "check"])
    parser.add_argument("--base", help="Compare a revision to HEAD instead of checking local edits")
    args = parser.parse_args()
    paths = changed_paths(args.base)
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT
    ))
    names = affected(metadata, paths)
    products = names & PRODUCTS
    libraries = {name for name in names if name.startswith(("crab-server-", "crab-cli-"))}
    print("Private libraries:", *sorted(libraries))
    print("Affected products:", *sorted(products))
    targets = libraries if args.mode == "test" else products
    if targets:
        command = ["cargo", args.mode, "--locked"]
        for name in sorted(targets):
            command.extend(["-p", name])
        print(*command, flush=True)
        return subprocess.call(command, cwd=ROOT)


if __name__ == "__main__":
    raise SystemExit(main())
