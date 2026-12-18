"""Exercise isolated hosted fixtures and check the installed CLI's public command tree."""

from pathlib import Path
import re
import subprocess
import tempfile
import time
import traceback


def commands(binary):
    def children(*path):
        output = subprocess.check_output([binary, *path, "--help"], text=True, timeout=15)
        heading = "Commands:" if path else "Crab Server"
        section = output.partition("\n" + heading + "\n")[2].split("\n\n", 1)[0]
        names = re.findall(r"^  ([a-z][a-z0-9-]*)\s+", section, re.MULTILINE)
        if not names:
            assert path and "<COMMAND>" not in output, f"Missing command help for {path}"
            yield path
        for name in names:
            if name != "help":
                yield from children(*path, name)

    # These Git commands support both hosted HTTPS and direct storage.
    return set(children()) | {(name,) for name in ("clone", "push", "pull", "ship")}


def suite(main, binary, server, moto, scenarios):
    samples = {command: [] for command in commands(binary)}

    def measure(args, **kwargs):
        start = time.monotonic()
        result = subprocess.run(args, **kwargs)
        if args[0] == "crab" and result.returncode == 0:
            # Record only verbs discovered from help. Never record user inputs or output.
            for path, times in samples.items():
                if tuple(args[1:1 + len(path)]) == path:
                    times.append(round((time.monotonic() - start) * 1000))
                    break
        return result

    failed = []
    for scenario in scenarios:
        name = scenario or "git"
        print(f"Starting {name}", flush=True)
        try:
            with tempfile.TemporaryDirectory() as directory:
                main(Path(directory), binary, server, moto, scenario, measure)
        except Exception:
            failed.append(name)
            traceback.print_exc()
        else:
            print(f"Passed {name}", flush=True)

    missing = []
    for path, times in sorted(samples.items()):
        name = " ".join(path)
        if not times:
            missing.append(name)
            continue
        times.sort()
        print(f"{name} successes={len(times)} p50_ms={times[(len(times)-1)//2]} max_ms={times[-1]}")
    if failed or missing:
        raise SystemExit(f"Failed scenarios {failed}, missing successful commands {missing}")
    print(f"Passed {len(scenarios)} scenarios covering {len(samples)} hosted commands")
