"""Measure the signed Crab Agent trial on a disposable Linux Docker host."""
import argparse
from pathlib import Path
import os
import subprocess
import time

from actions.qualify_pressure import inventory

CASES = {
    "build": ("signed_agent_sandbox_builds_the_committed_crab_tree", "AgentSandbox", 1),
    "issue": ("qualification::signed_agent_sandbox_repairs_crab_through_review", "AgentSandbox", 2),
    "repair": ("signed_agent_sandbox_reconstructs_after_each_command", "AgentSandbox", 3),
    "browser": ("signed_agent_sandbox_tests_a_rust_and_react_repair_in_chromium", "AgentSandbox", 3),
    "import": ("signed_agent_sandbox_imports_only_selected_outputs_into_the_draft", "AgentSandbox", 2),
    "revoke": ("signed_agent_sandbox_stops_on_cancellation_or_revocation", "AgentSandbox", 2),
    "loss": ("signed_agent_sandbox_lost_during_execution_pauses_without_retry", "AgentSandbox", 1),
    "required": (
        "actions_gate::signed_actions_repairs_a_failed_required_workflow_through_a_reviewed_follow_up",
        "ActionSandbox", 3,
    ),
}
SLICE = Path("/sys/fs/cgroup/system.slice")


def sample(peaks):
    # The test uses an empty daemon. Sample counters without running anything
    # in the sandbox or collecting command arguments, environment or logs.
    for group in SLICE.glob("docker-*.scope"):
        container = group.name[7:-6]
        try:
            cpu = dict(line.split() for line in (group / "cpu.stat").read_text().splitlines())
            memory = int((group / "memory.peak").read_text())
            writes = sum(int(field[7:]) for field in (group / "io.stat").read_text().split()
                         if field.startswith("wbytes="))
        except FileNotFoundError:
            # The provider may finish removing this cgroup between reads.
            continue
        peaks[container] = int(cpu["usage_usec"]), memory, writes


def lifecycle(since, peaks, guest_class, expected):
    events = subprocess.check_output([
        "docker", "--host", "unix:///var/run/docker.sock", "events",
        "--since", since, "--until", str(int(time.time()) + 1),
        "--filter", "type=container",
        "--filter", "label=cellule.user.approval",
        "--filter", "event=start", "--filter", "event=destroy",
        "--format", '{{.Actor.ID}} {{.Action}} {{.TimeNano}} {{index .Actor.Attributes "cellule.class"}}',
    ], text=True, timeout=15)
    starts = {}
    ends = {}
    for line in events.splitlines():
        container, event, timestamp, observed = line.split()
        if observed != guest_class:
            raise SystemExit(f"expected only {guest_class} guests")
        records = starts if event == "start" else ends
        if container in records:
            raise SystemExit(f"duplicate {event} for a sandbox")
        records[container] = int(timestamp)
    if len(starts) != expected or starts.keys() != ends.keys():
        raise SystemExit(f"expected {expected} guests, saw {len(starts)} starts and {len(ends)} destroys")
    previous = 0
    for index, (container, start) in enumerate(starts.items(), 1):
        if start < previous or ends[container] <= start or container not in peaks:
            raise SystemExit("overlapping guests or missing lifecycle sample")
        previous = ends[container]
        cpu, memory, writes = peaks[container]
        print(f"guest {index} lifetime_ms={(previous - start) // 1_000_000} "
              f"cpu_us={cpu} peak_bytes={memory} block_write_bytes={writes}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Linux crab-server library test executable")
    parser.add_argument("--scenario", choices=CASES, default="repair")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    suffix, guest_class, expected = CASES[args.scenario]
    case = f"api::agents::tests::{suffix}"
    listing = subprocess.check_output([binary, "--list", "--exact", case, "--ignored"],
                                      text=True, timeout=15)
    if f"{case}: test" not in listing.splitlines():
        parser.error("missing the signed Linux test")
    before = inventory()
    if before[0] or not SLICE.is_dir():
        parser.error("requires an empty Docker daemon and systemd cgroups v2")
    peaks = {}
    since = f"{time.time():.6f}"
    deadline = time.monotonic() + (750 if args.scenario in ("build", "issue") else 390)
    try:
        with subprocess.Popen([binary, "--test-threads=1", "--ignored", "--nocapture",
                               "--exact", case], cwd=Path(__file__).resolve().parents[1],
                              env={**os.environ, "RUST_MIN_STACK": "8388608"}) as trial:
            try:
                while trial.poll() is None:
                    if time.monotonic() >= deadline:
                        raise SystemExit("signed trial timed out")
                    sample(peaks)
                    time.sleep(0.1)
            finally:
                if trial.poll() is None:
                    trial.kill()
        if trial.returncode:
            raise SystemExit(trial.returncode)
    finally:
        if inventory() != before:
            raise SystemExit("container, network or volume inventory changed")
    print("original daemon inventory restored")
    lifecycle(since, peaks, guest_class, expected)


if __name__ == "__main__":
    main()
