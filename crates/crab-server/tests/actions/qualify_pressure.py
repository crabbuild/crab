"""Run one split-role probe with a bounded writer on its Linux scratch disk."""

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


def main(binary):
    # A stale binary also exits successfully when --exact matches zero tests.
    case = "host::api_routes_to_runner_and_retires_at_capacity"
    listing = subprocess.check_output([binary, "--list", "--exact", case], text=True)
    if f"{case}: test" not in listing.splitlines():
        raise SystemExit("missing split-role fleet test")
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
            return probe.returncode


if __name__ == "__main__":
    _, path = sys.argv
    sys.exit(main(path))
