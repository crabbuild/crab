"""Run serial runner or HTTP probes with a bounded writer on the Linux scratch disk."""

import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time


PROBE_SECONDS = 150
STOP_SECONDS = 5
HTTP_PROBES = {
    "cache": "api::actions::tests::cache_saves_after_success_and_restores_across_jobs_and_attempts",
    "push-filter": "api::actions::tests::push_filters_use_net_changes_even_after_an_intermediate_edit",
    "rerun": "api::actions::tests::signed_rerun_checks_out_retained_commit_and_keeps_attempt_artifacts_separate",
}
OPT_IN_PROBES = {
    "compute-pids": "host::compute_runner_retires_at_pid_limit",
    "compute-burst": "host::compute_runner_retires_after_pid_burst",
    "compute-guarded": "host::compute_runner_preserves_runtime_headroom",
    "spool": "host::exited_jobs_hold_both_output_slots_until_retirement",
    **HTTP_PROBES,
}


def stalls():
    # Linux PSI counts microseconds with at least one task stalled on I/O.
    some = Path("/proc/pressure/io").read_text().splitlines()[0]
    return int(some.split("total=")[1])


def inventory():
    # Match the fixture's socket even if the caller selected another context.
    docker = ["docker", "--host", "unix:///var/run/docker.sock"]
    containers = subprocess.check_output(
        [*docker, "ps", "--all", "--no-trunc", "--quiet"], text=True, timeout=10,
    )
    networks = subprocess.check_output(
        [*docker, "network", "ls", "--no-trunc", "--quiet"], text=True, timeout=10,
    )
    volumes = subprocess.check_output(
        [*docker, "volume", "ls", "--quiet"], text=True, timeout=10,
    )
    return set(containers.splitlines()), set(networks.splitlines()), set(volumes.splitlines())


@contextmanager
def disk_pressure():
    scratch = os.environ["TMPDIR"]
    stop = threading.Event()
    count = 0
    failure = None
    block = os.urandom(64 * 1024)

    def write():
        nonlocal count, failure
        try:
            with tempfile.TemporaryFile(dir=scratch) as disk:
                while not stop.is_set():
                    # Reuse 8 MiB. Only charge syncs completed during the probe.
                    disk.seek((count % 128) * len(block))
                    disk.write(block)
                    disk.flush()
                    os.fdatasync(disk.fileno())
                    if stop.is_set():
                        break
                    count += 1
                    stop.wait(0.025)
        except Exception as error:
            # Let the fleet finish its normal teardown before failing the run.
            failure = error

    # A stalled fdatasync must not disable the shutdown deadline. The writer
    # owns its file so even closing it cannot block the watchdog thread.
    writer = threading.Thread(target=write, daemon=True)
    before = stalls()
    start = time.monotonic()
    try:
        writer.start()
        yield
    finally:
        stop.set()
        elapsed = time.monotonic() - start
        pressure = (stalls() - before) / (elapsed * 1_000_000)
        if writer.is_alive():
            writer.join(timeout=STOP_SECONDS)
        print(f"{elapsed:.2f}s, {count} syncs, {count * len(block)} bytes, "
              f"I/O PSI some {pressure:.1%}")
    if writer.is_alive():
        raise TimeoutError("disk pressure writer failed to stop")
    if failure:
        raise failure
    if not count or pressure <= 0:
        raise SystemExit("no measured disk pressure during the probe")


def trial(binary, case):
    # The opt-in HTTP probes exercise two workflows in sequence, one
    # per filter or attempt. Keep the normal serving lease throughout.
    http = case in HTTP_PROBES.values()
    flags = ["--ignored"] if case in OPT_IN_PROBES.values() else []
    deadline = PROBE_SECONDS * (2 if http else 1)
    try:
        with disk_pressure():
            probe = subprocess.Popen([binary, *flags, "--exact", case, "--test-threads=1", "--nocapture"])
            try:
                result = probe.wait(timeout=deadline)
                if result:
                    raise subprocess.CalledProcessError(result, probe.args)
            finally:
                if probe.poll() is None:
                    probe.kill()
                    probe.wait(timeout=STOP_SECONDS)
    except subprocess.CalledProcessError as error:
        return error.returncode
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--profile", choices=["basic", "standard-4", *OPT_IN_PROBES], default="basic")
    args = parser.parse_args()
    if args.trials < 1:
        parser.error("--trials must be positive")
    # A stale binary also exits successfully when --exact matches zero tests.
    case = {
        "basic": "host::api_routes_to_runner_and_retires_at_capacity",
        "standard-4": "host::compute_runner_retires_at_capacity_with_server_deadlines",
        **OPT_IN_PROBES,
    }[args.profile]
    listing = [args.binary, "--list", "--exact", case]
    for flags, expected in [([], True), (["--ignored"], args.profile in OPT_IN_PROBES)]:
        tests = subprocess.check_output([*listing, *flags], text=True, timeout=15)
        if (f"{case}: test" in tests.splitlines()) != expected:
            raise SystemExit(f"missing test or incorrect ignored status for {case}")
    containers, networks, volumes = inventory()
    if containers:
        raise SystemExit("dedicated Docker daemon is not empty")
    for number in range(1, args.trials + 1):
        print(f"{args.profile} trial {number}/{args.trials}", flush=True)
        # A failed open can strand a helper or an unstarted job. Preserve
        # the original failure and report immutable IDs even on timeout.
        try:
            result = trial(args.binary, case)
        finally:
            containers, after, remaining = inventory()
            changed = containers or after != networks or remaining != volumes
            if changed:
                print(f"probe inventory changed: containers={sorted(containers)} "
                      f"added networks={sorted(after - networks)} "
                      f"removed networks={sorted(networks - after)} "
                      f"added volumes={sorted(remaining - volumes)} "
                      f"removed volumes={sorted(volumes - remaining)}", file=sys.stderr)
        if result or changed:
            return result or 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
