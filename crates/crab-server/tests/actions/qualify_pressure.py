"""Run serial split-role probes with a bounded writer on its Linux scratch disk."""

import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def stalls():
    # Linux PSI counts microseconds with at least one task stalled on I/O.
    some = Path("/proc/pressure/io").read_text().splitlines()[0]
    return int(some.split("total=")[1])


def inventory():
    # Match the fixture's socket even if the caller selected another context.
    docker = ["docker", "--host", "unix:///var/run/docker.sock"]
    containers = subprocess.check_output(
        [*docker, "ps", "--all", "--quiet"], text=True, timeout=10,
    )
    if containers.strip():
        raise SystemExit("dedicated Docker daemon is not empty")
    networks = subprocess.check_output(
        [*docker, "network", "ls", "--no-trunc", "--quiet"], text=True, timeout=10,
    )
    return set(networks.splitlines())


def trial(binary, case):
    start = time.monotonic()
    before = stalls()
    count = 0
    block = os.urandom(64 * 1024)
    with tempfile.TemporaryFile(dir=os.environ["TMPDIR"]) as disk:
        with subprocess.Popen([
            binary, "--exact", case,
            "--test-threads=1", "--nocapture",
        ]) as probe:
            try:
                while probe.poll() is None:
                    if time.monotonic() - start >= 150:
                        raise TimeoutError("fleet probe exceeded 150 seconds")
                    # Reuse 8 MiB. The pause bounds the offered write rate.
                    disk.seek((count % 128) * len(block))
                    disk.write(block)
                    disk.flush()
                    os.fdatasync(disk.fileno())
                    count += 1
                    time.sleep(0.025)
            finally:
                if probe.poll() is None:
                    probe.kill()
                elapsed = time.monotonic() - start
                pressure = (stalls() - before) / (elapsed * 1_000_000)
                print(f"{elapsed:.2f}s, {count} syncs, {count * len(block)} bytes, "
                      f"I/O PSI some {pressure:.1%}")
            if probe.returncode == 0 and (not count or pressure <= 0):
                raise SystemExit("no measured disk pressure during the fleet probe")
            return probe.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("--trials", type=int, default=1)
    args = parser.parse_args()
    if args.trials < 1:
        parser.error("--trials must be positive")
    # A stale binary also exits successfully when --exact matches zero tests.
    case = "host::api_routes_to_runner_and_retires_at_capacity"
    listing = subprocess.check_output([args.binary, "--list", "--exact", case], text=True)
    if f"{case}: test" not in listing.splitlines():
        raise SystemExit("missing split-role fleet test")
    networks = inventory()
    for number in range(1, args.trials + 1):
        print(f"fleet trial {number}/{args.trials}", flush=True)
        result = trial(args.binary, case)
        if result:
            return result
        # A second cold open must start without any prior job or test bridge.
        if inventory() != networks:
            raise SystemExit("network inventory changed after fleet shutdown")
    return 0


if __name__ == "__main__":
    sys.exit(main())
