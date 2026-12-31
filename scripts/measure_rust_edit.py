"""Measure warm Cargo feedback in a disposable checkout on Linux or macOS."""

import argparse
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import tempfile
import time


def measure(command):
    rebuilt = []
    waits = []
    # Keep stdout for machine-readable artifacts and stderr for Cargo diagnostics.
    with tempfile.TemporaryFile(mode="w+") as artifacts:
        start = time.monotonic()
        with subprocess.Popen(command, stdout=artifacts, stderr=subprocess.PIPE, text=True) as cargo:
            for line in cargo.stderr:
                print(line, file=sys.stderr, end="")
                if "Blocking" in line:
                    waits.append(line.strip())
            _, status, usage = os.wait4(cargo.pid, 0)
            cargo.returncode = os.waitstatus_to_exitcode(status)
        elapsed = time.monotonic() - start
        artifacts.seek(0)
        for line in artifacts:
            if not line.startswith("{"):
                print(line, end="", file=sys.stderr)
                continue
            try:
                item = json.loads(line)
            except json.JSONDecodeError:
                continue
            if item.get("reason") == "compiler-artifact" and not item["fresh"]:
                target = item["target"]
                rebuilt.append([target["name"], target["kind"], item["profile"]["test"]])
    if cargo.returncode:
        raise subprocess.CalledProcessError(cargo.returncode, command)
    return {
        "seconds": round(elapsed, 3),
        "peak_mib": round(usage.ru_maxrss / (1024**2 if sys.platform == "darwin" else 1024), 1),
        "rebuilt": rebuilt,
        "blocking": waits,
    }


def benchmark(command, samples, edit):
    if edit:
        filename, before, after = edit
        path = Path(filename)
        original = path.read_bytes()
        if (not before or before == after or "\n" in before + after
                or original.count(before.encode()) != 1):
            raise ValueError("choose one unique single-line replacement")
        alternate = original.replace(before.encode(), after.encode())
        current = original

    print(json.dumps({"warmup": measure(command)}), flush=True)
    times = []
    try:
        for i in range(samples):
            if edit:
                if path.read_bytes() != current:
                    raise RuntimeError(f"{path} changed during measurement")
                current = original if i % 2 else alternate
                path.write_bytes(current)
            sample = measure(command)
            print(json.dumps({"sample": i + 1, **sample}), flush=True)
            times.append(sample["seconds"])
    finally:
        # Never overwrite an unrelated edit made while Cargo was running.
        if edit and current != original and path.read_bytes() == current:
            path.write_bytes(original)
    print(json.dumps({"median_s": statistics.median(times), "range_s": [min(times), max(times)]}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--edit", nargs=3, metavar=("FILE", "BEFORE", "AFTER"))
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("action", choices=["check", "build", "test"])
    parser.add_argument("args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be positive")
    if args.edit:
        path = Path(args.edit[0])
        if path.is_symlink() or path.suffix != ".rs":
            parser.error("choose a tracked Rust source")
        subprocess.run(["git", "ls-files", "--error-unmatch", "--", str(path)],
                       stdout=subprocess.DEVNULL, check=True)
        subprocess.run(["git", "diff", "--quiet", "HEAD", "--", str(path)], check=True)
    command = ["cargo", args.action, "--locked", "--timings",
               "--message-format=json-render-diagnostics", *args.args]
    print(json.dumps({
        "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        "host": [platform.system(), platform.machine()],
        "rustc": subprocess.check_output(["rustc", "-V"], text=True).strip(),
        "cargo": subprocess.check_output(["cargo", "-V"], text=True).strip(),
        "command": command, "edit": args.edit,
    }), flush=True)
    benchmark(command, args.samples, args.edit)


if __name__ == "__main__":
    main()
