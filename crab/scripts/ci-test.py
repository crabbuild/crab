"""Stream test diagnostics and keep only bounded aggregate counts as CI evidence."""

from collections import Counter
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def counts(label, line):
    line = re.sub(r"\x1b\[[0-9;]*m", "", line).strip()
    if label in ("catalog", "probes"):
        if match := re.fullmatch(r"Ran (\d+) tests? in .+s", line):
            return {"tests": int(match[1])}
        return {key: int(n) for key, n in re.findall(r"(skipped|failures|errors)=(\d+)", line)}
    if label == "collector":
        if match := re.fullmatch(r"(?:ℹ|#) (tests|pass|fail|skipped|todo) (\d+)", line):
            return {match[1]: int(match[2])}
        return {}
    if not re.match(r"^(test result: (ok|FAILED)\.|Tests\s+\d+)", line):
        return {}
    return {key: int(n) for n, key in re.findall(r"(\d+) (passed|failed|ignored|skipped|filtered out|todo)\b", line)}


def main(label, command):
    root = Path(os.environ["RUNNER_TEMP"])
    env = os.environ.copy()
    browser = label.startswith("browser-")
    if browser:
        # The JSON report contains test paths and output. Only retain its counters.
        report = root / "playwright.json"
        env["PLAYWRIGHT_JSON_OUTPUT_FILE"] = str(report)
        command.append("--reporter=list,json")
    totals = Counter()
    # Cellule bounds each step stream. Keep the beginning and end of a
    # verbose suite while counting every result and preserving its exit.
    bounded = env.get("RUNNER_ENVIRONMENT") == "self-hosted"
    written = 0
    tail = bytearray()
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env) as process:
        for line in iter(lambda: process.stdout.readline(65536), b""):
            if not bounded or written < 256 * 1024:
                sys.stdout.buffer.write(line)
                sys.stdout.buffer.flush()
            else:
                tail.extend(line)
                del tail[:-65536]
            written += len(line)
            totals.update(counts(label, line.decode(errors="replace")))
    if tail:
        sys.stdout.buffer.write(b"\n--- final test output ---\n" + tail)
    if browser and report.exists():
        stats = json.loads(report.read_bytes())["stats"]
        totals = {"passed": stats["expected"], "failed": stats["unexpected"],
                  "flaky": stats["flaky"], "skipped": stats["skipped"]}
    result = dict(suite=label, exit=process.returncode, counts=dict(totals),
                  run=env["GITHUB_RUN_ID"], attempt=int(env["GITHUB_RUN_ATTEMPT"]), tested=env["GITHUB_SHA"])
    with (root / "tests.jsonl").open("a") as evidence:
        print(json.dumps(result), file=evidence)
    if not process.returncode and not totals:
        raise SystemExit(f"{label} produced no test counts")
    return process.returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1], sys.argv[2:]))
