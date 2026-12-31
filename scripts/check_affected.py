"""Run private library tests or check the products affected by a Git diff."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = {"crab-cli", "crab-server"}
LANCE = Path("server/lance-reader")
# The standalone decoder imports these by #[path], outside Cargo's graph.
LANCE_SOURCES = {
    Path("server/crates/sql-worker/src/policy.rs"),
    Path("server/crates/sql-worker/src/sum.rs"),
}


def affected(metadata, paths):
    root = Path(metadata["workspace_root"])
    packages = metadata["packages"]
    directories = {
        Path(p["manifest_path"]).parent.relative_to(root): p["name"] for p in packages
    }
    selected = set()
    for path in paths:
        if path.is_relative_to(LANCE):
            selected.add("crab-lance-reader")
            continue
        if path in LANCE_SOURCES:
            selected.add("crab-lance-reader")
        # Start at the deepest manifest so a leaf edit does not select siblings.
        owner = next((directories[d] for d in path.parents if d in directories), None)
        if owner:
            selected.add(owner)
        elif path.is_relative_to("packages/ui") or path == Path("packages/web/crab.optimized.svg"):
            selected.add("crab-server")
        else:
            # Workspace inputs, removed manifests and unowned sources can affect
            # every crate. Never silently drop a deleted or renamed package.
            selected.update(directories.values())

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
        return [Path("Cargo.toml"), LANCE / "Cargo.toml"]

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
    parser.add_argument("mode", choices=["test", "check", "list"])
    parser.add_argument("--base", help="Compare a revision to HEAD instead of checking local edits")
    args = parser.parse_args()
    paths = changed_paths(args.base)
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT
    ))
    names = affected(metadata, paths)
    if args.mode == "list":
        for name in sorted(names):
            print(name)
        return 0
    return run_targets(args.mode, names)


def run_targets(mode, names):
    products = sorted(names & PRODUCTS)
    libraries = sorted(name for name in names if name.startswith(("crab-server-", "crab-cli-")))
    targets = libraries if mode == "test" else products
    label = "Focused Rust tests" if mode == "test" else "Affected application checks"
    lines = [f"### {label}"]
    commands = []
    if targets:
        command = ["cargo", mode, "--locked"]
        for name in targets:
            command.extend(["-p", name])
        commands.append((command, ", ".join(targets)))
    reader = ["cargo", "check", "--locked", "--manifest-path", str(LANCE / "Cargo.toml")]
    if mode == "check" and "crab-lance-reader" in names:
        commands.append((reader, "crab-lance-reader"))

    status = 0
    for command, description in commands:
        print(*command, flush=True)
        start = time.monotonic()
        status = subprocess.call(command, cwd=ROOT)
        duration = time.monotonic() - start
        result = "Failed" if status else "Passed"
        lines.append(f"{result} in {duration:.2f} s for {description}.")
        if status:
            break
    if not commands:
        lines.append("Skipped. No private library tests selected." if mode == "test"
                     else "Skipped. No affected applications.")
    if mode == "test" and "crab-lance-reader" in names:
        lines.append(f"Check the standalone Lance reader with `{' '.join(reader)}`.")
    if mode == "test" and products:
        flags = " ".join(f"-p {name}" for name in products)
        lines.append(f"Check the affected applications with `cargo check --locked {flags}`.")
        if "crab-server" in products:
            lines.append("Build the embedded UI before checking the server.")
    report = "\n\n".join(lines)
    print(report)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as output:
            print(report, file=output)
    return status


if __name__ == "__main__":
    raise SystemExit(main())
